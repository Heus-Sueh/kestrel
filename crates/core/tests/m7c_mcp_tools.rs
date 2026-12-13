use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::domain::{
    AppSettings, CapabilitySupport, ChatRequest, ChatStreamEvent, ConversationId,
    ConversationRecord, ConversationSummary, FinishReason, McpServerConfig, McpServerId,
    McpServerStatus, Message, MessageFinalize, MessageId, MessageRole, MessageStatus,
    ModelCapabilities, ModelId, ModelInfo, ModelListFilter, ModelUserSettings, PendingToolApproval,
    ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind, ProviderStatus, SearchHit,
    SecretRef, ToolApprovalDecision, ToolDefinition, ToolExecutionResult, qualify_mcp_tool_name,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, ToolActivityPhase};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream, McpClient, ProviderFactory};
use kestrel_core::ports::storage::{
    ConversationRepository, McpServerRepository, ModelSettingsRepository, ProviderRepository,
    SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use serde_json::json;
use tokio_util::sync::CancellationToken;

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct MemSettings(Mutex<AppSettings>);
impl SettingsStore for MemSettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let s = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(s) })
    }
    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        *self.0.lock().unwrap() = settings.clone();
        Box::pin(async { Ok(()) })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let d = AppSettings::default();
        *self.0.lock().unwrap() = d.clone();
        Box::pin(async move { Ok(d) })
    }
}

struct MemSecrets;
impl SecretStore for MemSecrets {
    fn resolve<'a>(
        &'a self,
        _: &'a ProviderId,
        _: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn store_keyring<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_keyring<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn set_session_secret<'a>(
        &'a self,
        _: &'a ProviderId,
        _: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_session_secret<'a>(
        &'a self,
        _: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct MemProviders(Mutex<Vec<ProviderConfig>>);
impl ProviderRepository for MemProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        g.retain(|p| p.id != provider.id);
        g.push(provider);
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().retain(|p| &p.id != id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemModelSettings(Mutex<HashMap<(ProviderId, ModelId), ModelUserSettings>>);
impl ModelSettingsRepository for MemModelSettings {
    fn get_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>> {
        let val = self
            .0
            .lock()
            .unwrap()
            .get(&(provider_id.clone(), model_id.clone()))
            .cloned();
        Box::pin(async move { Ok(val) })
    }
    fn upsert_model_settings(
        &self,
        settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.0.lock().unwrap().insert(
            (settings.provider_id.clone(), settings.model_id.clone()),
            settings,
        );
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemMcpServers(Mutex<Vec<McpServerConfig>>);
impl McpServerRepository for MemMcpServers {
    fn list_mcp_servers(&self) -> BoxFuture<'_, Result<Vec<McpServerConfig>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_mcp_server(
        &self,
        server: McpServerConfig,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        g.retain(|s| s.id != server.id);
        g.push(server);
        Box::pin(async { Ok(()) })
    }
    fn delete_mcp_server<'a>(
        &'a self,
        server_id: &'a McpServerId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().retain(|s| &s.id != server_id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemConversations {
    convs: Mutex<HashMap<ConversationId, ConversationRecord>>,
    msgs: Mutex<HashMap<ConversationId, Vec<Message>>>,
}

impl ConversationRepository for MemConversations {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.convs.lock().unwrap().insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }
    fn get_conversation<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        let c = self.convs.lock().unwrap().get(id).cloned();
        Box::pin(async move { Ok(c) })
    }
    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.convs.lock().unwrap().insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }
    fn delete_conversation<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.convs.lock().unwrap().remove(id);
        self.msgs.lock().unwrap().remove(id);
        Box::pin(async { Ok(()) })
    }
    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        let out = self
            .convs
            .lock()
            .unwrap()
            .values()
            .map(|c| ConversationSummary {
                id: c.id.clone(),
                title: c.title.clone(),
                project_id: c.project_id.clone(),
                provider_id: c.provider_id.clone(),
                model_id: c.model_id.clone(),
                active_leaf_message_id: c.active_leaf_message_id.clone(),
                archived: c.archived,
                created_at: c.created_at,
                updated_at: c.updated_at,
            })
            .collect();
        Box::pin(async move { Ok(out) })
    }
    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        if let Some(c) = self.convs.lock().unwrap().get_mut(&msg.conversation_id) {
            c.active_leaf_message_id = Some(msg.id.clone());
        }
        self.msgs
            .lock()
            .unwrap()
            .entry(msg.conversation_id.clone())
            .or_default()
            .push(msg);
        Box::pin(async { Ok(()) })
    }
    fn checkpoint_message<'a>(
        &'a self,
        _: &'a MessageId,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut guard = self.msgs.lock().unwrap();
        for list in guard.values_mut() {
            if let Some(m) = list.iter_mut().find(|m| m.id == update.message_id) {
                m.content = update.content.clone();
                m.reasoning = update.reasoning.clone();
                m.status = update.status;
                m.metadata = update.metadata.clone();
                m.error_code = update.error_code.clone();
                m.error_message = update.error_message.clone();
                m.usage = update.usage;
                m.completed_at = Some(update.completed_at);
            }
        }
        Box::pin(async { Ok(()) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async { Err(StorageError::NotFound("unused".into())) })
    }
    fn list_active_branch<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let list = self
            .msgs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(list) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        id: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let list = self
            .msgs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(list) })
    }
    fn delete_message_subtree<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn search_fts<'a>(
        &'a self,
        _: &'a str,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct FakeMcpClient {
    tools: Vec<ToolDefinition>,
    invocations: Mutex<Vec<(String, serde_json::Value)>>,
    disconnect_all_count: Mutex<usize>,
}

impl FakeMcpClient {
    fn new(tools: Vec<ToolDefinition>) -> Self {
        Self {
            tools,
            invocations: Mutex::new(Vec::new()),
            disconnect_all_count: Mutex::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.invocations.lock().unwrap().len()
    }
}

impl McpClient for FakeMcpClient {
    fn connect_and_list_tools(
        &self,
        _config: McpServerConfig,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ToolDefinition>, ProviderError>> {
        let tools = self.tools.clone();
        Box::pin(async move { Ok(tools) })
    }

    fn call_tool(
        &self,
        _config: McpServerConfig,
        tool_call_id: String,
        tool_name: String,
        arguments: serde_json::Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolExecutionResult, ProviderError>> {
        self.invocations
            .lock()
            .unwrap()
            .push((tool_name.clone(), arguments.clone()));
        Box::pin(async move {
            let expr = arguments
                .get("expr")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            Ok(ToolExecutionResult {
                tool_call_id,
                content: format!("result({expr}) = 42"),
                is_error: false,
            })
        })
    }

    fn disconnect_server<'a>(&'a self, _server_id: &'a McpServerId) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn disconnect_all(&self) -> BoxFuture<'_, ()> {
        *self.disconnect_all_count.lock().unwrap() += 1;
        Box::pin(async {})
    }
}

struct FakeToolProvider {
    id: ProviderId,
    models: Vec<ModelInfo>,
    recorded_requests: Arc<Mutex<Vec<ChatRequest>>>,
    responses: Arc<Mutex<Vec<Vec<ChatStreamEvent>>>>,
}

impl AiProvider for FakeToolProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Lemonade
    }
    fn display_name(&self) -> &str {
        "Fake Tool Provider"
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn health_check(
        &self,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: Some("1.0".into()),
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }
    fn list_models(
        &self,
        _: ModelListFilter,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        let models = self.models.clone();
        Box::pin(async move { Ok(models) })
    }
    fn chat_stream(
        &self,
        request: ChatRequest,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        self.recorded_requests.lock().unwrap().push(request);
        let events = {
            let mut guard = self.responses.lock().unwrap();
            if guard.is_empty() {
                vec![
                    ChatStreamEvent::ContentDelta("Fallback".into()),
                    ChatStreamEvent::Finished {
                        finish_reason: FinishReason::Stop,
                    },
                ]
            } else {
                guard.remove(0)
            }
        };
        let s: ChatEventStream = Box::pin(stream::iter(events.into_iter().map(Ok)));
        Box::pin(async move { Ok(s) })
    }
}

struct StaticFactory(Arc<dyn AiProvider>);
impl ProviderFactory for StaticFactory {
    fn build(
        &self,
        _: &ProviderConfig,
        _: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::clone(&self.0))
    }
}

fn sample_provider_config(id: &ProviderId) -> ProviderConfig {
    ProviderConfig {
        id: id.clone(),
        kind: ProviderKind::Lemonade,
        display_name: "Fake Local".into(),
        base_url: "http://127.0.0.1:13305".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn sample_mcp_server() -> McpServerConfig {
    McpServerConfig {
        id: McpServerId::new("calc"),
        name: "Calculator MCP".into(),
        command: "python3".into(),
        args: vec!["-u".into(), "calc.py".into()],
        env: BTreeMap::new(),
        enabled: true,
        created_at: 10,
        updated_at: 10,
    }
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> ControlEvent
where
    F: FnMut(&ControlEvent) -> bool,
{
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ev = handle.recv_control().await.expect("control channel open");
            if pred(&ev) {
                return ev;
            }
        }
    })
    .await
    .expect("timed out waiting for control event")
}

async fn recv_collect_until<F>(handle: &mut CoreHandle, mut pred: F) -> Vec<ControlEvent>
where
    F: FnMut(&ControlEvent) -> bool,
{
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut events = Vec::new();
        loop {
            let ev = handle.recv_control().await.expect("control channel open");
            let matched = pred(&ev);
            events.push(ev);
            if matched {
                return events;
            }
        }
    })
    .await
    .expect("timed out waiting for control event")
}

#[tokio::test]
async fn m7c_tool_calling_requires_explicit_approval_and_gates_by_model_capability() {
    let pid = ProviderId::new("local-tools");
    let tool_model = ModelId::new("gemma-4-tools");
    let plain_model = ModelId::new("plain-text");

    let srv = sample_mcp_server();
    let qualified = qualify_mcp_tool_name(&srv.id, "eval");
    let tool_def = ToolDefinition {
        server_id: srv.id.clone(),
        server_name: srv.name.clone(),
        name: "eval".into(),
        qualified_name: qualified.clone(),
        description: "Evaluates math expressions".into(),
        input_schema: json!({"type": "object", "properties": {"expr": {"type": "string"}}}),
    };

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let responses = Arc::new(Mutex::new(vec![
        // Turn 1 (plain model): no tools sent, simple reply.
        vec![
            ChatStreamEvent::ContentDelta("Plain reply".into()),
            ChatStreamEvent::Finished {
                finish_reason: FinishReason::Stop,
            },
        ],
        // Turn 2 Round 1 (tool model): streams split ToolCallDelta + FinishReason::ToolCalls.
        vec![
            ChatStreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".into()),
                name: Some(qualified.clone()),
                arguments_delta: "{\"expr\":".into(),
            },
            ChatStreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments_delta: "\"6*7\"}".into(),
            },
            ChatStreamEvent::Finished {
                finish_reason: FinishReason::ToolCalls,
            },
        ],
        // Turn 2 Round 2 (tool model after tool result): final answer.
        vec![
            ChatStreamEvent::ContentDelta("The answer is 42.".into()),
            ChatStreamEvent::Finished {
                finish_reason: FinishReason::Stop,
            },
        ],
    ]));

    let provider = Arc::new(FakeToolProvider {
        id: pid.clone(),
        models: vec![
            ModelInfo {
                id: tool_model.clone(),
                display_name: "Gemma Tools".into(),
                provider_id: pid.clone(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: true,
                capabilities: ModelCapabilities {
                    supports_tools: CapabilitySupport::Supported,
                    ..Default::default()
                },
                labels: vec!["tools".into()],
            },
            ModelInfo {
                id: plain_model.clone(),
                display_name: "Plain Text".into(),
                provider_id: pid.clone(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: true,
                capabilities: ModelCapabilities {
                    supports_tools: CapabilitySupport::Unsupported,
                    ..Default::default()
                },
                labels: Vec::new(),
            },
        ],
        recorded_requests: Arc::clone(&recorded),
        responses: Arc::clone(&responses),
    });

    let convs = Arc::new(MemConversations::default());
    let mcp_repo = Arc::new(MemMcpServers::default());
    let mcp_client = Arc::new(FakeMcpClient::new(vec![tool_def]));

    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        convs.clone(),
        Arc::new(MemProviders(Mutex::new(vec![sample_provider_config(&pid)]))),
        Arc::new(MemSecrets),
    )
    .with_model_settings(Arc::new(MemModelSettings::default()))
    .with_mcp_servers(mcp_repo)
    .with_mcp_client(mcp_client.clone())
    .with_provider_factory(Arc::new(StaticFactory(provider)));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: pid.clone(),
            filter: ModelListFilter::AllCatalog,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    // Register and connect MCP server.
    handle
        .send_command(AppCommand::UpsertMcpServer(srv.clone()))
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::McpServersUpdated(_))
    })
    .await;

    handle
        .send_command(AppCommand::ConnectMcpServer {
            server_id: srv.id.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::McpServerStatusUpdated {
                status: McpServerStatus::Connected { tools },
                ..
            } if tools.len() == 1
        )
    })
    .await;

    // 1. Plain model MUST NOT receive any tools in ChatRequest.
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            content: "Hello".into(),
            provider_id: pid.clone(),
            model_id: plain_model,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    assert!(
        recorded.lock().unwrap()[0].tools.is_empty(),
        "non-tool model must not receive MCP tool definitions"
    );

    // 2. Tool-capable model receives tools, triggers approval modal, waits for Approve, executes tool, and finishes!
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            content: "What is 6*7?".into(),
            provider_id: pid.clone(),
            model_id: tool_model,
        })
        .unwrap();

    let request_events = recv_collect_until(&mut handle, |e| {
        matches!(e, ControlEvent::ToolApprovalRequested(_))
    })
    .await;
    let activity_phases = request_events
        .iter()
        .filter_map(|event| match event {
            ControlEvent::ToolActivityUpdated { phase, .. } => Some(*phase),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        activity_phases,
        [
            ToolActivityPhase::Requested,
            ToolActivityPhase::AwaitingApproval
        ]
    );
    let activity_summaries = request_events
        .iter()
        .filter_map(|event| match event {
            ControlEvent::ToolActivityUpdated { action_summary, .. } => {
                Some(action_summary.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(activity_summaries, ["Use eval", "Use eval"]);
    let approval_req: PendingToolApproval = match request_events.last().unwrap() {
        ControlEvent::ToolApprovalRequested(req) => req.clone(),
        _ => unreachable!(),
    };
    let conv_tools = approval_req.conversation_id.clone();
    assert_eq!(approval_req.tool_name, "eval");
    assert_eq!(approval_req.server_name, "Calculator MCP");
    assert_eq!(
        mcp_client.call_count(),
        0,
        "tool MUST NOT execute before explicit user approval"
    );

    handle
        .send_command(AppCommand::RespondToolApproval {
            approval_id: approval_req.approval_id,
            decision: ToolApprovalDecision::Approve,
        })
        .unwrap();

    let completion_events = recv_collect_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let activity_index = completion_events.iter().position(|event| {
        matches!(
            event,
            ControlEvent::ToolActivityUpdated {
                phase: ToolActivityPhase::Completed,
                ..
            }
        )
    });
    let generation_index = completion_events
        .iter()
        .position(|event| matches!(event, ControlEvent::GenerationCompleted { .. }));
    assert!(
        activity_index < generation_index,
        "tool completion activity must be delivered before generation completion"
    );

    assert_eq!(mcp_client.call_count(), 1);
    {
        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[1].tools.len(), 1);
        assert_eq!(reqs[1].tools[0].qualified_name, qualified);
        let round2_msgs = &reqs[2].messages;
        assert!(round2_msgs.iter().any(|m| {
            m.role == MessageRole::Assistant
                && m.tool_calls.len() == 1
                && m.tool_calls[0].id == "call_1"
        }));
        assert!(round2_msgs.iter().any(|m| {
            m.role == MessageRole::Tool
                && m.tool_call_id.as_deref() == Some("call_1")
                && m.content.contains("42")
        }));
    }

    let branch = convs.list_active_branch(&conv_tools).await.unwrap();
    assert!(
        branch
            .iter()
            .any(|m| m.role == MessageRole::Tool && m.content.contains("42"))
    );
    assert_eq!(
        branch.last().map(|m| m.content.as_str()),
        Some("The answer is 42.")
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ShutdownComplete)).await;
    join.await.unwrap();
    assert!(
        *mcp_client.disconnect_all_count.lock().unwrap() >= 1,
        "shutdown must disconnect all MCP servers"
    );
}

#[tokio::test]
async fn m7c_deny_and_cancel_never_execute_mcp_tool() {
    let pid = ProviderId::new("local-tools");
    let tool_model = ModelId::new("gemma-4-tools");
    let srv = sample_mcp_server();
    let qualified = qualify_mcp_tool_name(&srv.id, "eval");
    let tool_def = ToolDefinition {
        server_id: srv.id.clone(),
        server_name: srv.name.clone(),
        name: "eval".into(),
        qualified_name: qualified.clone(),
        description: "Evaluates math".into(),
        input_schema: json!({"type": "object"}),
    };

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let responses = Arc::new(Mutex::new(vec![
        // Deny case Round 1
        vec![
            ChatStreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_deny".into()),
                name: Some(qualified.clone()),
                arguments_delta: "{}".into(),
            },
            ChatStreamEvent::Finished {
                finish_reason: FinishReason::ToolCalls,
            },
        ],
        // Deny case Round 2
        vec![
            ChatStreamEvent::ContentDelta("Understood, skipped tool.".into()),
            ChatStreamEvent::Finished {
                finish_reason: FinishReason::Stop,
            },
        ],
        // Cancel case Round 1
        vec![
            ChatStreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_cancel".into()),
                name: Some(qualified.clone()),
                arguments_delta: "{}".into(),
            },
            ChatStreamEvent::Finished {
                finish_reason: FinishReason::ToolCalls,
            },
        ],
    ]));

    let provider = Arc::new(FakeToolProvider {
        id: pid.clone(),
        models: vec![ModelInfo {
            id: tool_model.clone(),
            display_name: "Gemma Tools".into(),
            provider_id: pid.clone(),
            recipe: None,
            backend: None,
            size_bytes: None,
            downloaded: true,
            loaded: true,
            capabilities: ModelCapabilities {
                supports_tools: CapabilitySupport::Supported,
                ..Default::default()
            },
            labels: vec!["tools".into()],
        }],
        recorded_requests: Arc::clone(&recorded),
        responses: Arc::clone(&responses),
    });

    let convs = Arc::new(MemConversations::default());
    let mcp_client = Arc::new(FakeMcpClient::new(vec![tool_def]));

    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        convs.clone(),
        Arc::new(MemProviders(Mutex::new(vec![sample_provider_config(&pid)]))),
        Arc::new(MemSecrets),
    )
    .with_model_settings(Arc::new(MemModelSettings::default()))
    .with_mcp_servers(Arc::new(MemMcpServers::default()))
    .with_mcp_client(mcp_client.clone())
    .with_provider_factory(Arc::new(StaticFactory(provider)));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;
    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: pid.clone(),
            filter: ModelListFilter::AllCatalog,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;
    handle
        .send_command(AppCommand::UpsertMcpServer(srv.clone()))
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::McpServersUpdated(_))
    })
    .await;
    handle
        .send_command(AppCommand::ConnectMcpServer {
            server_id: srv.id.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::McpServerStatusUpdated {
                status: McpServerStatus::Connected { .. },
                ..
            }
        )
    })
    .await;

    // 1. Deny flow
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            content: "Run dangerous tool".into(),
            provider_id: pid.clone(),
            model_id: tool_model.clone(),
        })
        .unwrap();
    let req1 = match recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ToolApprovalRequested(_))
    })
    .await
    {
        ControlEvent::ToolApprovalRequested(r) => r,
        _ => unreachable!(),
    };
    let conv_id = req1.conversation_id.clone();
    handle
        .send_command(AppCommand::RespondToolApproval {
            approval_id: req1.approval_id,
            decision: ToolApprovalDecision::Deny {
                reason: Some("Not allowed".into()),
            },
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    assert_eq!(mcp_client.call_count(), 0);
    let branch = convs.list_active_branch(&conv_id).await.unwrap();
    assert!(branch.iter().any(|m| {
        m.role == MessageRole::Tool
            && m.metadata.get("is_error").and_then(|v| v.as_bool()) == Some(true)
            && m.content.contains("Not allowed")
    }));

    // 2. Cancel while awaiting approval
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: Some(conv_id.clone()),
            content: "Run tool then cancel".into(),
            provider_id: pid,
            model_id: tool_model,
        })
        .unwrap();
    let _req2 = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ToolApprovalRequested(_))
    })
    .await;
    handle
        .send_command(AppCommand::CancelGeneration {
            conversation_id: conv_id.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::GenerationStopped { .. }
                | ControlEvent::MessageUpdated {
                    message: Message {
                        status: MessageStatus::Stopped,
                        ..
                    },
                    ..
                }
        )
    })
    .await;
    assert_eq!(mcp_client.call_count(), 0);

    handle.send_command(AppCommand::Shutdown).unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ShutdownComplete)).await;
    join.await.unwrap();
}
