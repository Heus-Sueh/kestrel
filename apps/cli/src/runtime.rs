//! Headless `AppCore` composition and command execution for `kestrel-cli`.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::chat_service::unix_timestamp_secs;
use kestrel_core::domain::{
    AssistantProfile, ChatMessage, ChatRequest, ConversationId, ConversationSummary, ExportFormat,
    McpServerConfig, McpServerId, McpServerStatus, MessageId, MessageRole, ModelCapabilities,
    ModelId, ModelInfo, ModelListFilter, PendingToolApproval, ProjectId, ProjectRecord,
    ProviderConfig, ProviderId, ProviderKind, SamplingParams, SkillScope, ToolApprovalDecision,
    default_assistant_profiles,
};
use kestrel_core::error::{CoreError, ProviderError, StorageError};
use kestrel_core::events::{
    AppCommand, ControlEvent, RepaintSignal, StreamDelta, StreamDeltaCoalescer,
};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{
    AssistantRepository, BackgroundJobRepository, ProjectRepository, ProviderRepository,
    SecretStore, SkillAndTemplateRepository, SkillStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_core::skills::default_prompt_templates;
use kestrel_core::structured::{StructuredOutputSpec, execute_structured_with_repair};
use kestrel_core::web_tools::WebToolProvider;
use kestrel_providers::{
    LemonadeProvider, OpenAiCompatibleProvider, StdioMcpClient, default_lemonade_config,
    default_web_search_provider,
};
use kestrel_storage::{
    LocalBlobStore, LocalExportFileStore, LocalSkillStore, SqliteStore, StrictSecretStore,
    TomlSettingsStore,
};
use kestrel_tools_coding::CodingToolProvider;
use kestrel_tools_work::WorkToolProvider;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::args::{ChatArgs, CliCommand, ParsedCli, ToolApprovalPolicy};
use crate::paths::AppPaths;

const KEYRING_SERVICE_NAME: &str = "kestrel";
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Errors surfaced by headless CLI execution.
#[derive(Debug, Error)]
pub enum CliRunError {
    #[error("failed to resolve Kestrel paths: {0}")]
    Paths(#[from] std::io::Error),
    #[error("failed to open SQLite store: {0}")]
    Storage(#[from] StorageError),
    #[error("core runtime error: {0}")]
    Core(#[from] CoreError),
    #[error("{0}")]
    Usage(String),
    #[error("{0}")]
    CommandFailed(String),
}

/// Injectable I/O and approval hooks so every CLI subcommand is testable headlessly.
pub struct CliIo<'a> {
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
    pub stdin_prompt: Option<String>,
    pub cancel: CancellationToken,
    pub prompt_tool_approval: Box<dyn FnMut(&PendingToolApproval) -> bool + Send + 'a>,
}

struct NotifyRepaint(Arc<Notify>);

impl RepaintSignal for NotifyRepaint {
    fn request_repaint(&self) {
        self.0.notify_one();
    }
}

struct CliProviderFactory;

impl ProviderFactory for CliProviderFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        match config.kind {
            ProviderKind::Lemonade => Ok(Arc::new(LemonadeProvider::new(config.clone(), secret)?)),
            ProviderKind::OpenAiCompatible => Ok(Arc::new(OpenAiCompatibleProvider::new(
                config.clone(),
                secret,
            )?)),
        }
    }
}

pub(crate) struct HeadlessSession {
    pub(crate) sqlite: Arc<SqliteStore>,
    skill_store: Arc<LocalSkillStore>,
    secret_store: Arc<StrictSecretStore>,
    pub(crate) handle: CoreHandle,
    join: JoinHandle<()>,
    pub(crate) notify: Arc<Notify>,
    providers: Vec<ProviderConfig>,
    conversations: Vec<ConversationSummary>,
    assistants: Vec<AssistantProfile>,
    mcp_servers: Vec<McpServerConfig>,
}

impl HeadlessSession {
    pub(crate) async fn start(paths: &AppPaths) -> Result<Self, CliRunError> {
        let sqlite = Arc::new(SqliteStore::open(paths.db_path.clone())?);
        seed_default_providers_if_empty(sqlite.as_ref()).await?;
        let _ = seed_default_assistants_if_empty(sqlite.as_ref()).await;
        let _ = seed_default_templates_if_empty(sqlite.as_ref()).await;

        let settings_store = Arc::new(TomlSettingsStore::new(paths.settings_path.clone()));
        let secret_store = Arc::new(StrictSecretStore::new(KEYRING_SERVICE_NAME));
        let skill_store = Arc::new(LocalSkillStore::for_user(paths.skills_dir.clone()));
        let deps = CoreDependencies::new(
            settings_store,
            sqlite.clone(),
            sqlite.clone(),
            secret_store.clone(),
        )
        .with_model_settings(sqlite.clone())
        .with_assistants(sqlite.clone())
        .with_projects(sqlite.clone())
        .with_goal_contracts(sqlite.clone())
        .with_agent_events(sqlite.clone())
        .with_resources(sqlite.clone())
        .with_plans(sqlite.clone())
        .with_learn(sqlite.clone())
        .with_memory_repo(sqlite.clone())
        .with_vector_store(sqlite.clone())
        .with_working_memory(sqlite.clone())
        .with_artifact_versions(sqlite.clone())
        .with_permission_audit(sqlite.clone())
        .with_staged_edits_repo(sqlite.clone())
        .with_jobs(sqlite.clone())
        .with_research_repo(sqlite.clone())
        .with_research_pdf_exporter(Arc::new(kestrel_tools_work::WorkResearchPdfExporter::new()))
        .with_data_dir(paths.data_dir.clone())
        .with_skill_store(skill_store.clone())
        .with_skills_repo(sqlite.clone())
        .with_mcp_servers(sqlite.clone())
        .with_mcp_client(Arc::new(StdioMcpClient::new()))
        .with_native_tool_provider(Arc::new(CodingToolProvider::new()))
        .with_native_tool_provider(Arc::new(WorkToolProvider::new()))
        .with_export_files(Arc::new(LocalExportFileStore::new()))
        .with_blobs(Arc::new(LocalBlobStore::new(paths.blobs_dir.clone())))
        .with_provider_factory(Arc::new(CliProviderFactory));
        let web_slot = kestrel_core::web_tools::DynamicWebSearchProvider::new(
            default_web_search_provider()
                .ok()
                .map(|p| Arc::new(p) as Arc<dyn kestrel_core::ports::provider::WebSearchProvider>),
        );
        let web_arc: Arc<dyn kestrel_core::ports::provider::WebSearchProvider> =
            Arc::new(web_slot.clone());
        let deps = deps
            .with_web_search_provider(Arc::clone(&web_arc))
            .with_web_search_slot(web_slot)
            .with_web_search_factory(Arc::new(kestrel_providers::HttpWebSearchProviderFactory))
            .with_native_tool_provider(Arc::new(WebToolProvider::new(web_arc)));

        let notify = Arc::new(Notify::new());
        let repaint: Arc<dyn RepaintSignal> = Arc::new(NotifyRepaint(Arc::clone(&notify)));
        let coalescer =
            StreamDeltaCoalescer::with_repaint_interval(Arc::clone(&repaint), Duration::ZERO);
        let (mut handle, join) = AppCore::spawn_with_coalescer(deps, repaint, coalescer);

        handle.send_command(AppCommand::LoadInitialState)?;

        let mut providers = Vec::new();
        let mut conversations = Vec::new();
        let mut assistants = Vec::new();
        let mut mcp_servers = Vec::new();

        tokio::time::timeout(COMMAND_TIMEOUT, async {
            let mut got_initial = false;
            loop {
                if got_initial {
                    // Drain any immediately queued post-init updates (assistants, mcp_servers).
                    while let Some(ev) = handle.try_recv_control() {
                        match ev {
                            ControlEvent::AssistantsUpdated(list) => assistants = list,
                            ControlEvent::McpServersUpdated(list) => mcp_servers = list,
                            _ => {}
                        }
                    }
                    break;
                }
                let Some(ev) = handle.recv_control().await else {
                    return Err(CliRunError::CommandFailed(
                        "core runtime terminated during startup".to_owned(),
                    ));
                };
                match ev {
                    ControlEvent::InitialStateLoaded {
                        conversations: c,
                        providers: p,
                        ..
                    } => {
                        conversations = c;
                        providers = p;
                        got_initial = true;
                        // Yield once so synchronously-emitted AssistantsUpdated / McpServersUpdated land.
                        tokio::task::yield_now().await;
                    }
                    ControlEvent::AssistantsUpdated(list) => assistants = list,
                    ControlEvent::McpServersUpdated(list) => mcp_servers = list,
                    ControlEvent::ErrorBanner(msg) => {
                        return Err(CliRunError::CommandFailed(msg));
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| CliRunError::CommandFailed("timed out loading initial state".to_owned()))??;

        // Also query assistants/mcp directly if core emitted them asynchronously or empty.
        if assistants.is_empty() {
            assistants = sqlite.list_assistants().await.unwrap_or_default();
        }
        if mcp_servers.is_empty() {
            use kestrel_core::ports::storage::McpServerRepository as _;
            mcp_servers = sqlite.list_mcp_servers().await.unwrap_or_default();
        }

        Ok(Self {
            sqlite,
            skill_store,
            secret_store,
            handle,
            join,
            notify,
            providers,
            conversations,
            assistants,
            mcp_servers,
        })
    }

    pub(crate) async fn shutdown(mut self) {
        let _ = self.handle.send_command(AppCommand::Shutdown);
        let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
            while let Some(ev) = self.handle.recv_control().await {
                if matches!(ev, ControlEvent::ShutdownComplete) {
                    break;
                }
            }
        })
        .await;
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut self.join)
            .await
            .is_err()
        {
            self.join.abort();
        }
        let _ = self.sqlite.shutdown().await;
    }

    pub(crate) fn resolve_provider(
        &self,
        requested: Option<&str>,
    ) -> Result<ProviderId, CliRunError> {
        if let Some(id) = requested {
            let pid = ProviderId::new(id);
            if self.providers.iter().any(|p| p.id == pid) {
                return Ok(pid);
            }
            return Err(CliRunError::Usage(format!(
                "provider '{id}' not found (run `kestrel providers list`)"
            )));
        }
        self.providers
            .iter()
            .find(|p| p.enabled)
            .or_else(|| self.providers.first())
            .map(|p| p.id.clone())
            .ok_or_else(|| CliRunError::CommandFailed("no providers configured".to_owned()))
    }

    pub(crate) async fn fetch_models(
        &mut self,
        provider_id: &ProviderId,
        filter: ModelListFilter,
    ) -> Result<Vec<ModelInfo>, CliRunError> {
        self.handle.send_command(AppCommand::RefreshModels {
            provider_id: provider_id.clone(),
            filter,
        })?;
        tokio::time::timeout(COMMAND_TIMEOUT, async {
            loop {
                let Some(ev) = self.handle.recv_control().await else {
                    return Err(CliRunError::CommandFailed(
                        "core closed while listing models".to_owned(),
                    ));
                };
                match ev {
                    ControlEvent::ModelsListed {
                        provider_id: pid,
                        models,
                    } if pid == *provider_id => return Ok(models),
                    ControlEvent::ErrorBanner(msg) => {
                        return Err(CliRunError::CommandFailed(msg));
                    }
                    _ => {}
                }
            }
        })
        .await
        .map_err(|_| CliRunError::CommandFailed("timed out listing models".to_owned()))?
    }
}

async fn cmd_research(
    session: &mut HeadlessSession,
    args: crate::args::ResearchArgs,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let provider_id = args
        .provider
        .map(ProviderId::new)
        .or_else(|| {
            session
                .providers
                .iter()
                .find(|p| p.enabled)
                .map(|p| p.id.clone())
        })
        .ok_or_else(|| CliRunError::CommandFailed("no enabled provider configured".to_owned()))?;
    let model_id = match args.model {
        Some(m) => ModelId::new(m),
        None => {
            let models = session
                .fetch_models(&provider_id, ModelListFilter::InstalledOnly)
                .await?;
            models.first().map(|m| m.id.clone()).ok_or_else(|| {
                CliRunError::CommandFailed("no installed model found; pass --model <id>".to_owned())
            })?
        }
    };
    let project_id = args.project.map(ProjectId::new);
    session.handle.send_command(AppCommand::StartDeepResearch {
        conversation_id: None,
        project_id,
        provider_id,
        model_id,
        topic: args.topic,
        budget: kestrel_core::research::ResearchBudget::default(),
    })?;

    let final_session = loop {
        tokio::select! {
            biased;
            () = io.cancel.cancelled() => {
                return Err(CliRunError::CommandFailed("research cancelled".to_owned()));
            }
            ev = session.handle.recv_control() => {
                let Some(ev) = ev else {
                    return Err(CliRunError::CommandFailed("core closed unexpectedly".to_owned()));
                };
                match ev {
                    ControlEvent::ToolApprovalRequested(req) => {
                        let decision = if args.approve_web {
                            ToolApprovalDecision::Approve
                        } else {
                            ToolApprovalDecision::Deny {
                                reason: Some(
                                    "Pass --approve-web to approve Deep Research budget."
                                        .to_owned(),
                                ),
                            }
                        };
                        session.handle.send_command(AppCommand::RespondToolApproval {
                            approval_id: req.approval_id,
                            decision,
                        })?;
                    }
                    ControlEvent::ResearchSessionUpdated(rec) => {
                        if rec.status.is_terminal() {
                            break rec;
                        }
                        if !json_mode {
                            let _ = writeln!(io.stderr, "[research] {} — {}", rec.status.label(), rec.current_stage.label());
                        }
                    }
                    ControlEvent::ErrorBanner(msg) => {
                        return Err(CliRunError::CommandFailed(msg));
                    }
                    _ => {}
                }
            }
        }
    };

    if let (Some(fmt), Some(out_path)) = (args.export, args.out) {
        session
            .handle
            .send_command(AppCommand::ExportResearchReport {
                session_id: final_session.id.clone(),
                format: fmt,
                destination_path: out_path,
            })?;
        while let Some(ev) = session.handle.recv_control().await {
            match ev {
                ControlEvent::ResearchReportExported { .. } => break,
                ControlEvent::ErrorBanner(msg) => return Err(CliRunError::CommandFailed(msg)),
                _ => {}
            }
        }
    }

    if json_mode {
        let json = serde_json::to_string_pretty(&final_session)
            .map_err(|e| CliRunError::CommandFailed(e.to_string()))?;
        writeln!(io.stdout, "{json}")?;
    } else if !final_session.report_markdown.is_empty() {
        writeln!(io.stdout, "{}", final_session.report_markdown)?;
    } else {
        writeln!(
            io.stdout,
            "Research session {} ended with status: {}",
            final_session.id,
            final_session.status.label()
        )?;
    }
    Ok(())
}

async fn seed_default_providers_if_empty(
    providers: &dyn ProviderRepository,
) -> Result<(), StorageError> {
    if providers.list_providers().await?.is_empty() {
        providers.upsert_provider(default_lemonade_config()).await?;
    }
    Ok(())
}

async fn seed_default_assistants_if_empty(
    assistants: &dyn AssistantRepository,
) -> Result<(), StorageError> {
    if assistants.list_assistants().await?.is_empty() {
        let now = unix_timestamp_secs();
        for profile in default_assistant_profiles(now) {
            assistants.upsert_assistant(profile).await?;
        }
    }
    Ok(())
}

async fn seed_default_templates_if_empty(
    repo: &dyn SkillAndTemplateRepository,
) -> Result<(), StorageError> {
    if repo.list_prompt_templates().await?.is_empty() {
        let now = unix_timestamp_secs();
        for tpl in default_prompt_templates(now) {
            repo.upsert_prompt_template(tpl).await?;
        }
    }
    Ok(())
}

/// Executes a parsed CLI command headlessly and shuts down cleanly.
pub async fn run_cli(parsed: ParsedCli, io: &mut CliIo<'_>) -> Result<(), CliRunError> {
    match parsed.command {
        CliCommand::Help => {
            writeln!(io.stdout, "{}", crate::args::HELP_TEXT)?;
            return Ok(());
        }
        CliCommand::Version => {
            if parsed.global.json {
                writeln!(
                    io.stdout,
                    "{}",
                    json!({ "name": "kestrel", "version": env!("CARGO_PKG_VERSION") })
                )?;
            } else {
                writeln!(io.stdout, "kestrel {}", env!("CARGO_PKG_VERSION"))?;
            }
            return Ok(());
        }
        CliCommand::Eval(args) => {
            return crate::eval::cmd_eval(args, parsed.global.json, io).await;
        }
        _ => {}
    }

    let paths = AppPaths::resolve(parsed.global.data_dir.clone())?;
    let mut session = HeadlessSession::start(&paths).await?;
    let json_mode = parsed.global.json;

    let result = match parsed.command {
        CliCommand::Help | CliCommand::Version | CliCommand::Eval(_) => Ok(()),
        CliCommand::Research(args) => cmd_research(&mut session, args, json_mode, io).await,
        CliCommand::ProvidersList => cmd_providers_list(&session, json_mode, io),
        CliCommand::ProvidersProbe { provider } => {
            cmd_providers_probe(&mut session, provider.as_deref(), json_mode, io).await
        }
        CliCommand::ModelsList { provider, all } => {
            cmd_models_list(&mut session, provider.as_deref(), all, json_mode, io).await
        }
        CliCommand::ConversationsList => cmd_conversations_list(&session, json_mode, io),
        CliCommand::ConversationsShow { conversation_id } => {
            cmd_conversations_show(&mut session, &conversation_id, json_mode, io).await
        }
        CliCommand::ConversationsSearch { query, limit } => {
            cmd_conversations_search(&mut session, &query, limit, json_mode, io).await
        }
        CliCommand::ConversationsExport {
            conversation_id,
            format,
            output,
        } => {
            cmd_conversations_export(
                &mut session,
                &conversation_id,
                format,
                output,
                json_mode,
                io,
            )
            .await
        }
        CliCommand::AssistantsList => cmd_assistants_list(&session, json_mode, io),
        CliCommand::McpList => cmd_mcp_list(&session, json_mode, io),
        CliCommand::McpProbe { server_id } => {
            cmd_mcp_probe(&mut session, &server_id, json_mode, io).await
        }
        CliCommand::ProjectsList { include_archived } => {
            cmd_projects_list(&session, include_archived, json_mode, io).await
        }
        CliCommand::ProjectsCreate {
            name,
            goal,
            instructions,
        } => cmd_projects_create(&session, name, goal, instructions, json_mode, io).await,
        CliCommand::JobsList { limit } => cmd_jobs_list(&session, limit, json_mode, io).await,
        CliCommand::SkillsList { project_id } => {
            cmd_skills_list(&session, project_id.as_deref(), json_mode, io).await
        }
        CliCommand::SkillsInstall {
            source_dir,
            project_id,
        } => cmd_skills_install(&session, &source_dir, project_id.as_deref(), json_mode, io).await,
        CliCommand::TemplatesList => cmd_templates_list(&session, json_mode, io).await,
        CliCommand::Chat(args) => cmd_chat(&mut session, args, json_mode, io).await,
    };

    session.shutdown().await;
    result
}

fn cmd_providers_list(
    session: &HeadlessSession,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    if json_mode {
        let rows: Vec<Value> = session
            .providers
            .iter()
            .map(|p| {
                json!({
                    "id": p.id.as_str(),
                    "kind": format!("{:?}", p.kind),
                    "display_name": p.display_name,
                    "base_url": p.base_url,
                    "api_prefix": p.api_prefix,
                    "enabled": p.enabled,
                    "has_api_key_ref": p.api_key_ref.is_some(),
                    "allow_insecure_http": p.allow_insecure_http,
                })
            })
            .collect();
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&rows).unwrap()
        )?;
    } else {
        for p in &session.providers {
            let status = if p.enabled { "enabled" } else { "disabled" };
            writeln!(
                io.stdout,
                "{}\t{}\t{}{}\t[{}]",
                p.id, p.display_name, p.base_url, p.api_prefix, status
            )?;
        }
    }
    Ok(())
}

async fn cmd_providers_probe(
    session: &mut HeadlessSession,
    provider_filter: Option<&str>,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let targets: Vec<ProviderId> = if let Some(req) = provider_filter {
        vec![session.resolve_provider(Some(req))?]
    } else {
        session
            .providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.id.clone())
            .collect()
    };

    let mut results: Vec<Value> = Vec::new();
    for pid in targets {
        session.handle.send_command(AppCommand::ProbeProvider {
            provider_id: pid.clone(),
        })?;
        let probe_res = tokio::time::timeout(COMMAND_TIMEOUT, async {
            loop {
                let Some(ev) = session.handle.recv_control().await else {
                    return Err(CliRunError::CommandFailed(
                        "core closed while probing provider".to_owned(),
                    ));
                };
                if let ControlEvent::ProviderHealthUpdated {
                    provider_id,
                    status,
                    unreachable_hint,
                } = ev
                    && provider_id == pid
                {
                    return Ok((status, unreachable_hint));
                }
            }
        })
        .await
        .map_err(|_| CliRunError::CommandFailed(format!("timed out probing provider '{pid}'")))??;

        let (status, hint) = probe_res;
        if json_mode {
            match status {
                Ok(st) => results.push(json!({
                    "provider_id": pid.as_str(),
                    "healthy": st.healthy,
                    "version": st.version,
                    "loaded_models": st.loaded_models.iter().map(|m| m.model_id.as_str()).collect::<Vec<_>>(),
                })),
                Err(err) => results.push(json!({
                    "provider_id": pid.as_str(),
                    "healthy": false,
                    "error": err,
                    "hint": hint,
                })),
            }
        } else {
            match status {
                Ok(st) => {
                    let ver = st.version.as_deref().unwrap_or("unknown");
                    writeln!(
                        io.stdout,
                        "{pid}: online (version {ver}, {} loaded)",
                        st.loaded_models.len()
                    )?;
                }
                Err(err) => {
                    writeln!(io.stdout, "{pid}: offline ({err})")?;
                }
            }
        }
    }

    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&results).unwrap()
        )?;
    }
    Ok(())
}

async fn cmd_models_list(
    session: &mut HeadlessSession,
    provider_filter: Option<&str>,
    all: bool,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let pid = session.resolve_provider(provider_filter)?;
    let filter = if all {
        ModelListFilter::AllCatalog
    } else {
        ModelListFilter::InstalledOnly
    };
    let models = session.fetch_models(&pid, filter).await?;

    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&models).unwrap()
        )?;
    } else if models.is_empty() {
        writeln!(io.stdout, "No models found for provider '{pid}'.")?;
    } else {
        for m in models {
            let state = if m.loaded {
                "loaded"
            } else if m.downloaded {
                "installed"
            } else {
                "available"
            };
            writeln!(io.stdout, "{}\t[{}]\t{}", m.id, state, m.display_name)?;
        }
    }
    Ok(())
}

fn cmd_conversations_list(
    session: &HeadlessSession,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&session.conversations).unwrap()
        )?;
    } else if session.conversations.is_empty() {
        writeln!(io.stdout, "No persisted conversations.")?;
    } else {
        for c in &session.conversations {
            let model = c
                .model_id
                .as_ref()
                .map(|m| m.as_str())
                .unwrap_or("no-model");
            writeln!(io.stdout, "{}\t{}\t({})", c.id, c.title, model)?;
        }
    }
    Ok(())
}

async fn cmd_conversations_show(
    session: &mut HeadlessSession,
    conversation_id: &str,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let cid = ConversationId::new(conversation_id);
    session.handle.send_command(AppCommand::LoadConversation {
        conversation_id: cid.clone(),
    })?;
    let (conv, messages) = tokio::time::timeout(COMMAND_TIMEOUT, async {
        loop {
            let Some(ev) = session.handle.recv_control().await else {
                return Err(CliRunError::CommandFailed(
                    "core closed while loading conversation".to_owned(),
                ));
            };
            match ev {
                ControlEvent::ConversationLoaded {
                    conversation,
                    messages,
                } if conversation.id == cid => return Ok((conversation, messages)),
                ControlEvent::ErrorBanner(msg) => return Err(CliRunError::CommandFailed(msg)),
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| CliRunError::CommandFailed("timed out loading conversation".to_owned()))??;

    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&json!({
                "conversation": conv,
                "messages": messages,
            }))
            .unwrap()
        )?;
    } else {
        writeln!(io.stdout, "# {} ({})", conv.title, conv.id)?;
        for msg in messages {
            writeln!(io.stdout, "\n[{}]", msg.role.as_str())?;
            writeln!(io.stdout, "{}", msg.content)?;
        }
    }
    Ok(())
}

async fn cmd_conversations_search(
    session: &mut HeadlessSession,
    query: &str,
    limit: usize,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let req_id = 1u64;
    session
        .handle
        .send_command(AppCommand::SearchConversations {
            request_id: req_id,
            query: query.to_owned(),
            limit,
        })?;
    let hits = tokio::time::timeout(COMMAND_TIMEOUT, async {
        loop {
            let Some(ev) = session.handle.recv_control().await else {
                return Err(CliRunError::CommandFailed(
                    "core closed while searching".to_owned(),
                ));
            };
            match ev {
                ControlEvent::SearchResults {
                    request_id, hits, ..
                } if request_id == req_id => return Ok(hits),
                ControlEvent::ErrorBanner(msg) => return Err(CliRunError::CommandFailed(msg)),
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| CliRunError::CommandFailed("timed out searching conversations".to_owned()))??;

    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&hits).unwrap()
        )?;
    } else if hits.is_empty() {
        writeln!(io.stdout, "No matches for '{query}'.")?;
    } else {
        for hit in hits {
            writeln!(
                io.stdout,
                "{}\t{}\t{}",
                hit.conversation_id, hit.title, hit.snippet
            )?;
        }
    }
    Ok(())
}

async fn cmd_conversations_export(
    session: &mut HeadlessSession,
    conversation_id: &str,
    format: ExportFormat,
    output: Option<std::path::PathBuf>,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let cid = ConversationId::new(conversation_id);
    session
        .handle
        .send_command(AppCommand::ExportConversation {
            conversation_id: cid.clone(),
            format,
            target_path: output.clone(),
        })?;
    let (content, written_path) = tokio::time::timeout(COMMAND_TIMEOUT, async {
        loop {
            let Some(ev) = session.handle.recv_control().await else {
                return Err(CliRunError::CommandFailed(
                    "core closed while exporting conversation".to_owned(),
                ));
            };
            match ev {
                ControlEvent::ConversationExported {
                    conversation_id: got,
                    content,
                    saved_path,
                    ..
                } if got == cid => return Ok((content, saved_path)),
                ControlEvent::ErrorBanner(msg) => return Err(CliRunError::CommandFailed(msg)),
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| CliRunError::CommandFailed("timed out exporting conversation".to_owned()))??;

    if let Some(path) = written_path {
        if json_mode {
            writeln!(
                io.stdout,
                "{}",
                json!({
                    "conversation_id": cid.as_str(),
                    "format": format.extension(),
                    "written_path": path.to_string_lossy(),
                })
            )?;
        } else {
            writeln!(io.stdout, "Exported to {}", path.display())?;
        }
    } else {
        write!(io.stdout, "{content}")?;
        if !content.ends_with('\n') {
            writeln!(io.stdout)?;
        }
    }
    Ok(())
}

fn cmd_assistants_list(
    session: &HeadlessSession,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&session.assistants).unwrap()
        )?;
    } else if session.assistants.is_empty() {
        writeln!(io.stdout, "No assistants configured.")?;
    } else {
        for a in &session.assistants {
            writeln!(io.stdout, "{}\t{}\t{}", a.id, a.name, a.description)?;
        }
    }
    Ok(())
}

fn cmd_mcp_list(
    session: &HeadlessSession,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    if json_mode {
        let rows: Vec<Value> = session
            .mcp_servers
            .iter()
            .map(|s| {
                json!({
                    "id": s.id.as_str(),
                    "name": s.name,
                    "command": s.command,
                    "args": s.args,
                    "env_keys": s.env.keys().collect::<Vec<_>>(),
                    "enabled": s.enabled,
                })
            })
            .collect();
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&rows).unwrap()
        )?;
    } else if session.mcp_servers.is_empty() {
        writeln!(io.stdout, "No MCP servers configured.")?;
    } else {
        for s in &session.mcp_servers {
            let state = if s.enabled { "enabled" } else { "disabled" };
            writeln!(
                io.stdout,
                "{}\t{}\t[{}]\t{} {}",
                s.id,
                s.name,
                state,
                s.command,
                s.args.join(" ")
            )?;
        }
    }
    Ok(())
}

async fn cmd_mcp_probe(
    session: &mut HeadlessSession,
    server_id: &str,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let sid = McpServerId::new(server_id);
    if !session.mcp_servers.iter().any(|s| s.id == sid) {
        return Err(CliRunError::Usage(format!(
            "MCP server '{server_id}' not found (run `kestrel mcp list`)"
        )));
    }
    session.handle.send_command(AppCommand::ConnectMcpServer {
        server_id: sid.clone(),
    })?;
    let status = tokio::time::timeout(COMMAND_TIMEOUT, async {
        loop {
            let Some(ev) = session.handle.recv_control().await else {
                return Err(CliRunError::CommandFailed(
                    "core closed while probing MCP server".to_owned(),
                ));
            };
            if let ControlEvent::McpServerStatusUpdated {
                server_id: got,
                status,
            } = ev
                && got == sid
            {
                if matches!(status, McpServerStatus::Connecting) {
                    continue;
                }
                return Ok(status);
            }
        }
    })
    .await
    .map_err(|_| CliRunError::CommandFailed(format!("timed out probing MCP server '{sid}'")))??;

    match status {
        McpServerStatus::Connected { tools } => {
            if json_mode {
                writeln!(
                    io.stdout,
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "server_id": sid.as_str(),
                        "connected": true,
                        "tools": tools,
                    }))
                    .unwrap()
                )?;
            } else {
                writeln!(
                    io.stdout,
                    "{sid}: connected ({} tools discovered)",
                    tools.len()
                )?;
                for tool in tools {
                    writeln!(io.stdout, "  - {}: {}", tool.name, tool.description)?;
                }
            }
            Ok(())
        }
        McpServerStatus::Error(err) => Err(CliRunError::CommandFailed(format!(
            "MCP server '{sid}' failed: {err}"
        ))),
        McpServerStatus::Disconnected | McpServerStatus::Connecting => Err(
            CliRunError::CommandFailed(format!("MCP server '{sid}' disconnected unexpectedly")),
        ),
    }
}

async fn cmd_chat(
    session: &mut HeadlessSession,
    args: ChatArgs,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let prompt = match args.prompt.as_deref() {
        Some("-") | None => io
            .stdin_prompt
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                CliRunError::Usage(
                    "chat prompt is required (pass a prompt argument or pipe stdin)".to_owned(),
                )
            })?,
        Some(text) if !text.trim().is_empty() => text.to_owned(),
        Some(_) => {
            return Err(CliRunError::Usage(
                "chat prompt must not be empty".to_owned(),
            ));
        }
    };

    let provider_id = session.resolve_provider(args.provider.as_deref())?;
    let models = session
        .fetch_models(&provider_id, ModelListFilter::AllCatalog)
        .await
        .unwrap_or_default();

    let model_id = if let Some(ref m) = args.model {
        ModelId::new(m.clone())
    } else {
        models
            .iter()
            .find(|m| m.loaded)
            .or_else(|| models.iter().find(|m| m.downloaded))
            .or_else(|| models.first())
            .map(|m| m.id.clone())
            .ok_or_else(|| {
                CliRunError::Usage(format!(
                    "no model specified and provider '{provider_id}' returned no models (pass --model <ID>)"
                ))
            })?
    };

    if args.enable_mcp && !args.ephemeral {
        let enabled_ids: Vec<McpServerId> = session
            .mcp_servers
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.id.clone())
            .collect();
        for sid in enabled_ids {
            session.handle.send_command(AppCommand::ConnectMcpServer {
                server_id: sid.clone(),
            })?;
            let _ = tokio::time::timeout(COMMAND_TIMEOUT, async {
                loop {
                    let Some(ev) = session.handle.recv_control().await else {
                        break;
                    };
                    if let ControlEvent::McpServerStatusUpdated {
                        server_id: got,
                        status,
                    } = ev
                        && got == sid
                        && !matches!(status, McpServerStatus::Connecting)
                    {
                        if let McpServerStatus::Error(err) = status {
                            let _ = writeln!(io.stderr, "[mcp:{sid}] connection error: {err}");
                        }
                        break;
                    }
                }
            })
            .await;
        }
    }

    if let Some(ref schema_path) = args.schema_path {
        return cmd_chat_structured(
            session,
            &provider_id,
            &model_id,
            &prompt,
            args.system.as_deref(),
            schema_path,
            args.max_repairs,
            json_mode,
            io,
        )
        .await;
    }

    let assistant_id = if let Some(ref query) = args.assistant {
        let found = session
            .assistants
            .iter()
            .find(|a| a.id.as_str() == query || a.name.eq_ignore_ascii_case(query))
            .ok_or_else(|| {
                CliRunError::Usage(format!(
                    "assistant '{query}' not found (run `kestrel assistants list`)"
                ))
            })?;
        Some(found.id.clone())
    } else {
        None
    };

    let target_conv_id = if args.ephemeral {
        let eph_id = ConversationId::new_ulid();
        let asst_msg_id = MessageId::new_ulid();
        session
            .handle
            .send_command(AppCommand::SendEphemeralMessage {
                conversation_id: eph_id.clone(),
                assistant_message_id: asst_msg_id,
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                history: vec![ChatMessage::text(MessageRole::User, prompt)],
                system_prompt: args.system.unwrap_or_default(),
                params: SamplingParams::default(),
            })?;
        Some(eph_id)
    } else {
        let conv_opt = args.conversation.map(ConversationId::new);
        if let Some(asst_id) = assistant_id {
            session
                .handle
                .send_command(AppCommand::SendMessageWithImages {
                    conversation_id: conv_opt.clone(),
                    provider_id: provider_id.clone(),
                    model_id: model_id.clone(),
                    assistant_id: Some(asst_id),
                    project_id: None,
                    content: prompt,
                    images: Vec::new(),
                })?;
        } else {
            session.handle.send_command(AppCommand::SendMessage {
                conversation_id: conv_opt.clone(),
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                content: prompt,
            })?;
        }
        conv_opt
    };

    let mut active_conv_id = target_conv_id;
    let mut collected_content = String::new();
    let mut collected_reasoning = String::new();
    let mut tool_events: Vec<Value> = Vec::new();
    let mut usage_json: Option<Value> = None;
    let mut context_report_json: Option<Value> = None;
    let mut cancel_sent = false;
    let mut terminal_error: Option<String> = None;
    let mut stopped = false;

    loop {
        tokio::select! {
            biased;
            () = io.cancel.cancelled(), if !cancel_sent => {
                cancel_sent = true;
                if let Some(ref cid) = active_conv_id {
                    let _ = session.handle.send_command(AppCommand::CancelGeneration {
                        conversation_id: cid.clone(),
                    });
                }
            }
            () = session.notify.notified() => {
                let deltas = session.handle.drain_stream_deltas();
                flush_deltas(
                    &deltas,
                    json_mode,
                    args.show_reasoning,
                    &mut collected_content,
                    &mut collected_reasoning,
                    io,
                )?;
            }
            maybe_ev = session.handle.recv_control() => {
                // Always flush any pending deltas before handling control events to preserve strict ordering.
                let deltas = session.handle.drain_stream_deltas();
                flush_deltas(
                    &deltas,
                    json_mode,
                    args.show_reasoning,
                    &mut collected_content,
                    &mut collected_reasoning,
                    io,
                )?;

                let Some(ev) = maybe_ev else {
                    terminal_error = Some("core runtime closed before completion".to_owned());
                    break;
                };

                match ev {
                    ControlEvent::GenerationStarted { conversation_id, .. } => {
                        active_conv_id = Some(conversation_id);
                    }
                    ControlEvent::ToolApprovalRequested(req) => {
                        let decision = match args.tool_policy {
                            ToolApprovalPolicy::Approve => ToolApprovalDecision::Approve,
                            ToolApprovalPolicy::Deny => ToolApprovalDecision::Deny {
                                reason: Some("Denied by CLI default --tool-policy deny".to_owned()),
                            },
                            ToolApprovalPolicy::Prompt => {
                                let approved = (io.prompt_tool_approval)(&req);
                                if approved {
                                    ToolApprovalDecision::Approve
                                } else {
                                    ToolApprovalDecision::Deny {
                                        reason: Some("Denied by user in CLI prompt".to_owned()),
                                    }
                                }
                            }
                        };
                        let approved_flag = matches!(decision, ToolApprovalDecision::Approve);
                        tool_events.push(json!({
                            "server": req.server_name,
                            "tool": req.tool_name,
                            "approved": approved_flag,
                        }));
                        session.handle.send_command(AppCommand::RespondToolApproval {
                            approval_id: req.approval_id,
                            decision,
                        })?;
                    }
                    ControlEvent::ContextAssembled { report, .. } => {
                        context_report_json = serde_json::to_value(report).ok();
                    }
                    ControlEvent::GenerationStatsUpdated { stats, .. } => {
                        usage_json = Some(json!({
                            "prompt_tokens": stats.prompt_tokens,
                            "completion_tokens": stats.completion_tokens,
                            "tokens_per_second": stats.tokens_per_second,
                            "time_to_first_token_ms": stats.time_to_first_token_ms,
                        }));
                    }
                    ControlEvent::GenerationCompleted { conversation_id, .. } => {
                        active_conv_id = Some(conversation_id);
                        break;
                    }
                    ControlEvent::GenerationStopped { conversation_id, .. } => {
                        active_conv_id = Some(conversation_id);
                        stopped = true;
                        break;
                    }
                    ControlEvent::GenerationFailed { error, .. } => {
                        terminal_error = Some(error);
                        break;
                    }
                    ControlEvent::ErrorBanner(msg) => {
                        terminal_error = Some(msg);
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(err) = terminal_error {
        return Err(CliRunError::CommandFailed(err));
    }

    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&json!({
                "conversation_id": active_conv_id.as_ref().map(|c| c.as_str()),
                "ephemeral": args.ephemeral,
                "provider_id": provider_id.as_str(),
                "model_id": model_id.as_str(),
                "stopped": stopped,
                "content": collected_content,
                "reasoning": if collected_reasoning.is_empty() { Value::Null } else { Value::String(collected_reasoning) },
                "tool_approvals": tool_events,
                "usage": usage_json,
                "context_report": context_report_json,
            }))
            .unwrap()
        )?;
    } else if !collected_content.is_empty() && !collected_content.ends_with('\n') {
        writeln!(io.stdout)?;
    }
    io.stdout.flush()?;

    Ok(())
}

fn flush_deltas(
    deltas: &[StreamDelta],
    json_mode: bool,
    show_reasoning: bool,
    collected_content: &mut String,
    collected_reasoning: &mut String,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let mut wrote_stdout = false;
    let mut wrote_stderr = false;
    for delta in deltas {
        if !delta.reasoning_append.is_empty() {
            collected_reasoning.push_str(&delta.reasoning_append);
            if !json_mode && show_reasoning {
                write!(io.stderr, "{}", delta.reasoning_append)?;
                wrote_stderr = true;
            }
        }
        if !delta.content_append.is_empty() {
            collected_content.push_str(&delta.content_append);
            if !json_mode {
                write!(io.stdout, "{}", delta.content_append)?;
                wrote_stdout = true;
            }
        }
    }
    if wrote_stdout {
        io.stdout.flush()?;
    }
    if wrote_stderr {
        io.stderr.flush()?;
    }
    Ok(())
}

async fn cmd_projects_list(
    session: &HeadlessSession,
    include_archived: bool,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let projects = session.sqlite.list_projects(include_archived).await?;
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&projects).unwrap()
        )?;
    } else if projects.is_empty() {
        writeln!(io.stdout, "No projects configured.")?;
    } else {
        for p in projects {
            let state = if p.archived { "archived" } else { "active" };
            writeln!(io.stdout, "{}\t{}\t[{}]\t{}", p.id, p.name, state, p.goal)?;
        }
    }
    Ok(())
}

async fn cmd_projects_create(
    session: &HeadlessSession,
    name: String,
    goal: String,
    instructions: String,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let now = unix_timestamp_secs();
    let project = ProjectRecord {
        id: ProjectId::new_ulid(),
        name,
        goal,
        instructions,
        root_dir: None,
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: now,
        updated_at: now,
    };
    project.validate()?;
    session.sqlite.upsert_project(project.clone()).await?;
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&project).unwrap()
        )?;
    } else {
        writeln!(
            io.stdout,
            "Created project '{}' ({})",
            project.name, project.id
        )?;
    }
    Ok(())
}

async fn cmd_jobs_list(
    session: &HeadlessSession,
    limit: usize,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let jobs = session.sqlite.list_jobs(limit).await?;
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&jobs).unwrap()
        )?;
    } else if jobs.is_empty() {
        writeln!(io.stdout, "No background jobs recorded.")?;
    } else {
        for j in jobs {
            writeln!(
                io.stdout,
                "{}\t[{}]\t{:.0}%\t{}\t{}",
                j.id,
                j.status.as_str(),
                j.progress * 100.0,
                j.title,
                j.summary
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_chat_structured(
    session: &HeadlessSession,
    provider_id: &ProviderId,
    model_id: &ModelId,
    prompt: &str,
    system_prompt: Option<&str>,
    schema_path: &std::path::Path,
    max_repairs: usize,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let schema_raw = std::fs::read_to_string(schema_path).map_err(|err| {
        CliRunError::CommandFailed(format!(
            "failed to read schema file '{}': {err}",
            schema_path.display()
        ))
    })?;
    let schema: Value = serde_json::from_str(&schema_raw).map_err(|err| {
        CliRunError::CommandFailed(format!(
            "invalid JSON Schema in '{}': {err}",
            schema_path.display()
        ))
    })?;
    let provider_cfg = session
        .providers
        .iter()
        .find(|p| &p.id == provider_id)
        .cloned()
        .ok_or_else(|| CliRunError::CommandFailed(format!("provider '{provider_id}' not found")))?;
    let secret = if let Some(ref secret_ref) = provider_cfg.api_key_ref {
        session
            .secret_store
            .resolve(provider_id, secret_ref)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let provider = CliProviderFactory
        .build(&provider_cfg, secret)
        .map_err(|err| CliRunError::CommandFailed(err.to_string()))?;

    let mut messages = Vec::new();
    if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
        messages.push(ChatMessage::text(MessageRole::System, sys));
    }
    messages.push(ChatMessage::text(MessageRole::User, prompt));

    let request = ChatRequest {
        model: model_id.clone(),
        messages,
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };
    let schema_name = schema_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("structured_output");
    let no_domain_validator: Option<&fn(&Value) -> Vec<kestrel_core::structured::ValidationIssue>> =
        None;
    let outcome = execute_structured_with_repair(
        provider.as_ref(),
        request,
        ModelCapabilities::default(),
        StructuredOutputSpec {
            name: schema_name,
            schema: &schema,
            max_repair_attempts: max_repairs,
        },
        no_domain_validator,
        io.cancel.clone(),
    )
    .await
    .map_err(|err| CliRunError::CommandFailed(err.to_string()))?;

    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&json!({
                "provider_id": provider_id.as_str(),
                "model_id": model_id.as_str(),
                "value": outcome.value,
                "attempts": outcome.attempts,
                "used_grammar_constraint": outcome.used_grammar_constraint,
                "extracted_from_wrapper": outcome.extracted_from_wrapper,
                "repair_history": outcome.repair_history,
            }))
            .unwrap()
        )?;
    } else {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&outcome.value).unwrap()
        )?;
    }
    io.stdout.flush()?;
    Ok(())
}

async fn cmd_skills_list(
    session: &HeadlessSession,
    project_id: Option<&str>,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let project_pair = if let Some(pid_str) = project_id {
        let pid = ProjectId::new(pid_str);
        let proj =
            session.sqlite.get_project(&pid).await?.ok_or_else(|| {
                CliRunError::CommandFailed(format!("project '{pid_str}' not found"))
            })?;
        proj.root_dir
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|r| (pid, std::path::PathBuf::from(r)))
    } else {
        None
    };
    let mut skills = session
        .skill_store
        .discover_skills(
            project_pair
                .as_ref()
                .map(|(pid, root)| (pid, root.as_path())),
        )
        .await?;
    let overrides = session
        .sqlite
        .list_skill_enabled_overrides()
        .await
        .unwrap_or_default();
    for s in &mut skills {
        if let Some(&enabled) = overrides.get(&s.id) {
            s.enabled = enabled;
        }
    }
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&skills).unwrap()
        )?;
    } else if skills.is_empty() {
        writeln!(io.stdout, "No Agent Skills discovered.")?;
    } else {
        for s in skills {
            let state = if s.enabled { "enabled" } else { "disabled" };
            writeln!(
                io.stdout,
                "@{}\t[{} · {}]\t{}\t({} refs)",
                s.slug,
                s.scope.label(),
                state,
                s.name,
                s.references.len()
            )?;
        }
    }
    Ok(())
}

async fn cmd_skills_install(
    session: &HeadlessSession,
    source_dir: &std::path::Path,
    project_id: Option<&str>,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let (scope, project_root) = if let Some(pid_str) = project_id {
        let pid = ProjectId::new(pid_str);
        let proj =
            session.sqlite.get_project(&pid).await?.ok_or_else(|| {
                CliRunError::CommandFailed(format!("project '{pid_str}' not found"))
            })?;
        let root = proj
            .root_dir
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .ok_or_else(|| {
                CliRunError::CommandFailed(format!(
                    "project '{pid_str}' has no root_dir configured"
                ))
            })?;
        (SkillScope::Project(pid), Some(root))
    } else {
        (SkillScope::Global, None)
    };
    let installed = session
        .skill_store
        .install_skill_from_dir(source_dir, scope, project_root.as_deref())
        .await?;
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&installed).unwrap()
        )?;
    } else {
        writeln!(
            io.stdout,
            "Installed skill @{} ({}) [{} · {} reference files]",
            installed.slug,
            installed.name,
            installed.scope.label(),
            installed.references.len()
        )?;
    }
    Ok(())
}

async fn cmd_templates_list(
    session: &HeadlessSession,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let templates = session.sqlite.list_prompt_templates().await?;
    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&templates).unwrap()
        )?;
    } else if templates.is_empty() {
        writeln!(io.stdout, "No prompt templates saved.")?;
    } else {
        for t in templates {
            writeln!(
                io.stdout,
                "{}\t[{}]\t{}\tvars={}",
                t.id,
                if t.category.is_empty() {
                    "General"
                } else {
                    t.category.as_str()
                },
                t.name,
                t.variables.join(",")
            )?;
        }
    }
    Ok(())
}
