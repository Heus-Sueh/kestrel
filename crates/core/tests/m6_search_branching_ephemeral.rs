use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::domain::{
    AppSettings, CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, ConversationId,
    ConversationRecord, ConversationSummary, FinishReason, Message, MessageBranchInfo,
    MessageFinalize, MessageId, MessageRole, MessageStatus, ModelCapabilities, ModelId, ModelInfo,
    ModelListFilter, ModelUserSettings, ProviderCapabilities, ProviderConfig, ProviderId,
    ProviderKind, ProviderStatus, SamplingParams, SearchHit, SecretRef,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream, ProviderFactory};
use kestrel_core::ports::storage::{
    ConversationRepository, ModelSettingsRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct CountingRepaint(AtomicUsize);

impl RepaintSignal for CountingRepaint {
    fn request_repaint(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct BranchingMemoryRepo {
    conversations: Mutex<BTreeMap<ConversationId, ConversationRecord>>,
    messages: Mutex<Vec<Message>>,
    write_count: AtomicUsize,
}

impl BranchingMemoryRepo {
    fn total_writes(&self) -> usize {
        self.write_count.load(Ordering::SeqCst)
    }

    fn branch_to(&self, conversation_id: &ConversationId, leaf: &MessageId) -> Vec<Message> {
        let msgs = self.messages.lock().unwrap();
        let by_id: HashMap<&MessageId, &Message> = msgs
            .iter()
            .filter(|m| &m.conversation_id == conversation_id)
            .map(|m| (&m.id, m))
            .collect();
        let mut out = Vec::new();
        let mut cursor = Some(leaf);
        while let Some(id) = cursor {
            let Some(msg) = by_id.get(id) else {
                break;
            };
            out.push((*msg).clone());
            cursor = msg.parent_id.as_ref();
        }
        out.reverse();
        out
    }
}

impl ConversationRepository for BranchingMemoryRepo {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        self.conversations
            .lock()
            .unwrap()
            .insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }

    fn get_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        let found = self
            .conversations
            .lock()
            .unwrap()
            .get(conversation_id)
            .cloned();
        Box::pin(async move { Ok(found) })
    }

    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.conversations.lock().unwrap();
        let Some(existing) = guard.get_mut(&conv.id) else {
            return Box::pin(async move {
                Err(StorageError::NotFound(format!(
                    "conversation '{}' not found",
                    conv.id
                )))
            });
        };
        let leaf = existing.active_leaf_message_id.clone();
        *existing = ConversationRecord {
            active_leaf_message_id: leaf,
            ..conv
        };
        Box::pin(async { Ok(()) })
    }

    fn delete_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        self.conversations.lock().unwrap().remove(conversation_id);
        self.messages
            .lock()
            .unwrap()
            .retain(|m| &m.conversation_id != conversation_id);
        Box::pin(async { Ok(()) })
    }

    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        let list = self
            .conversations
            .lock()
            .unwrap()
            .values()
            .map(|c| ConversationSummary {
                id: c.id.clone(),
                title: c.title.clone(),
                provider_id: c.provider_id.clone(),
                model_id: c.model_id.clone(),
                active_leaf_message_id: c.active_leaf_message_id.clone(),
                archived: c.archived,
                created_at: c.created_at,
                updated_at: c.updated_at,
            })
            .collect();
        Box::pin(async move { Ok(list) })
    }

    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        if let Some(conv) = self
            .conversations
            .lock()
            .unwrap()
            .get_mut(&msg.conversation_id)
        {
            conv.active_leaf_message_id = Some(msg.id.clone());
            conv.updated_at = conv.updated_at.max(msg.created_at);
        }
        self.messages.lock().unwrap().push(msg);
        Box::pin(async { Ok(()) })
    }

    fn checkpoint_message<'a>(
        &'a self,
        message_id: &'a MessageId,
        content: &'a str,
        reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        if let Some(m) = self
            .messages
            .lock()
            .unwrap()
            .iter_mut()
            .find(|m| &m.id == message_id)
        {
            m.content = content.to_owned();
            m.reasoning = reasoning.map(str::to_owned);
        }
        Box::pin(async { Ok(()) })
    }

    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        if let Some(m) = self
            .messages
            .lock()
            .unwrap()
            .iter_mut()
            .find(|m| m.id == update.message_id)
        {
            m.content = update.content;
            m.reasoning = update.reasoning;
            m.status = update.status;
            m.error_code = update.error_code;
            m.error_message = update.error_message;
            m.usage = update.usage;
            m.completed_at = Some(update.completed_at);
        }
        Box::pin(async { Ok(()) })
    }

    fn reopen_stopped_message<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        let msg = self
            .messages
            .lock()
            .unwrap()
            .iter()
            .find(|m| &m.id == message_id)
            .cloned()
            .ok_or_else(|| StorageError::NotFound(format!("message '{message_id}' not found")));
        Box::pin(async move { msg })
    }

    fn list_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let leaf = self
            .conversations
            .lock()
            .unwrap()
            .get(conversation_id)
            .and_then(|c| c.active_leaf_message_id.clone());
        let branch = match leaf {
            Some(l) => self.branch_to(conversation_id, &l),
            None => Vec::new(),
        };
        Box::pin(async move { Ok(branch) })
    }

    fn list_branch_to_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let branch = self.branch_to(conversation_id, message_id);
        Box::pin(async move { Ok(branch) })
    }

    fn delete_message_subtree<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        self.write_count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(None) })
    }

    fn search_fts<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>> {
        let needle = query.to_ascii_lowercase();
        let convs = self.conversations.lock().unwrap();
        let msgs = self.messages.lock().unwrap();
        let mut hits = Vec::new();
        for msg in msgs.iter() {
            if msg.content.to_ascii_lowercase().contains(&needle) {
                let title = convs
                    .get(&msg.conversation_id)
                    .map(|c| c.title.clone())
                    .unwrap_or_default();
                hits.push(SearchHit {
                    conversation_id: msg.conversation_id.clone(),
                    message_id: Some(msg.id.clone()),
                    title,
                    snippet: msg.content.clone(),
                });
                if hits.len() >= limit {
                    break;
                }
            }
        }
        Box::pin(async move { Ok(hits) })
    }

    fn list_branch_siblings<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        branch: &'a [Message],
    ) -> BoxFuture<'a, Result<BTreeMap<MessageId, MessageBranchInfo>, StorageError>> {
        let msgs = self.messages.lock().unwrap();
        let mut by_parent: HashMap<Option<MessageId>, Vec<MessageId>> = HashMap::new();
        for m in msgs
            .iter()
            .filter(|m| &m.conversation_id == conversation_id)
        {
            by_parent
                .entry(m.parent_id.clone())
                .or_default()
                .push(m.id.clone());
        }
        let mut out = BTreeMap::new();
        for m in branch {
            if let Some(siblings) = by_parent.get(&m.parent_id)
                && siblings.len() > 1
                && let Some(idx) = siblings.iter().position(|id| id == &m.id)
            {
                out.insert(
                    m.id.clone(),
                    MessageBranchInfo {
                        sibling_ids: siblings.clone(),
                        active_index: idx,
                    },
                );
            }
        }
        Box::pin(async move { Ok(out) })
    }

    fn switch_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        target_message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<MessageId, StorageError>> {
        let msgs = self.messages.lock().unwrap();
        if !msgs
            .iter()
            .any(|m| &m.conversation_id == conversation_id && &m.id == target_message_id)
        {
            return Box::pin(async move {
                Err(StorageError::NotFound(format!(
                    "message '{target_message_id}' not found"
                )))
            });
        }
        // Walk descendants to latest leaf.
        let mut current = target_message_id.clone();
        while let Some(child) = msgs.iter().rev().find(|m| {
            &m.conversation_id == conversation_id && m.parent_id.as_ref() == Some(&current)
        }) {
            current = child.id.clone();
        }
        if let Some(conv) = self.conversations.lock().unwrap().get_mut(conversation_id) {
            conv.active_leaf_message_id = Some(current.clone());
        }
        Box::pin(async move { Ok(current) })
    }
}

#[derive(Default)]
struct MemorySettings(Mutex<AppSettings>);

impl SettingsStore for MemorySettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let s = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(s) })
    }
    fn save(&self, settings: &AppSettings) -> BoxFuture<'_, Result<(), StorageError>> {
        *self.0.lock().unwrap() = settings.clone();
        Box::pin(async { Ok(()) })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let d = AppSettings::default();
        *self.0.lock().unwrap() = d.clone();
        Box::pin(async move { Ok(d) })
    }
}

#[derive(Default)]
struct MemoryProviders(Mutex<Vec<ProviderConfig>>);

impl ProviderRepository for MemoryProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        if let Some(existing) = g.iter_mut().find(|p| p.id == provider.id) {
            *existing = provider;
        } else {
            g.push(provider);
        }
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().retain(|p| &p.id != provider_id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemoryModelSettings;
impl ModelSettingsRepository for MemoryModelSettings {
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

#[derive(Default)]
struct NullSecrets;
impl SecretStore for NullSecrets {
    fn resolve<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn store_keyring<'a>(
        &'a self,
        _key: &'a str,
        _secret: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_keyring<'a>(&'a self, _key: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn set_session_secret<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _secret: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_session_secret<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct ScriptedProvider {
    id: ProviderId,
    replies: Mutex<VecDeque<Vec<String>>>,
    requests: Mutex<Vec<ChatRequest>>,
    hold_cancel: Mutex<Option<Arc<Notify>>>,
}

impl ScriptedProvider {
    fn new(id: &str, replies: Vec<Vec<String>>) -> Self {
        Self {
            id: ProviderId::new(id),
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
            hold_cancel: Mutex::new(None),
        }
    }
}

impl AiProvider for ScriptedProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }
    fn display_name(&self) -> &str {
        "Scripted Provider"
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn health_check<'a>(
        &'a self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: None,
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }
    fn list_models<'a>(
        &'a self,
        _filter: ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<ModelInfo>, ProviderError>> {
        let pid = self.id.clone();
        Box::pin(async move {
            Ok(vec![ModelInfo {
                id: ModelId::new("m1"),
                provider_id: pid,
                display_name: "m1".into(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: true,
                labels: Vec::new(),
                capabilities: ModelCapabilities {
                    supports_extended_samplers: CapabilitySupport::Unsupported,
                    ..ModelCapabilities::default()
                },
            }])
        })
    }
    fn chat_stream<'a>(
        &'a self,
        req: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ChatEventStream, ProviderError>> {
        self.requests.lock().unwrap().push(req);
        let hold = self.hold_cancel.lock().unwrap().take();
        let chunks = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| vec!["default".to_owned()]);
        Box::pin(async move {
            if let Some(gate) = hold {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let _ = tx
                        .send(Ok(ChatStreamEvent::ContentDelta("partial ".to_owned())))
                        .await;
                    gate.notify_one();
                    cancel.cancelled().await;
                });
                let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                });
                return Ok(Box::pin(stream) as ChatEventStream);
            }
            let mut events: Vec<Result<ChatStreamEvent, ProviderError>> = chunks
                .into_iter()
                .map(|c| Ok(ChatStreamEvent::ContentDelta(c)))
                .collect();
            events.push(Ok(ChatStreamEvent::Finished {
                finish_reason: FinishReason::Stop,
            }));
            Ok(Box::pin(stream::iter(events)) as ChatEventStream)
        })
    }
}

struct StaticFactory(Arc<dyn AiProvider>);
impl ProviderFactory for StaticFactory {
    fn build(
        &self,
        _config: &ProviderConfig,
        _resolved_secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::clone(&self.0))
    }
}

fn spawn_test_core(
    repo: Arc<BranchingMemoryRepo>,
    provider: Arc<ScriptedProvider>,
) -> (CoreHandle, tokio::task::JoinHandle<()>) {
    let provider_cfg = ProviderConfig {
        id: provider.id.clone(),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "Test".into(),
        base_url: "https://example.test".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    };
    let providers = Arc::new(MemoryProviders(Mutex::new(vec![provider_cfg])));
    let deps = CoreDependencies::new(
        Arc::new(MemorySettings::default()),
        repo,
        providers,
        Arc::new(NullSecrets),
    )
    .with_model_settings(Arc::new(MemoryModelSettings))
    .with_provider_factory(Arc::new(StaticFactory(provider)));
    AppCore::spawn(deps, Arc::new(CountingRepaint::default()))
}

async fn next_event(handle: &mut CoreHandle) -> ControlEvent {
    tokio::time::timeout(Duration::from_secs(3), handle.recv_control())
        .await
        .expect("timed out waiting for control event")
        .expect("control channel closed")
}

#[tokio::test]
async fn regenerate_emits_branch_siblings_immediately_and_switch_branch_reloads_version() {
    let repo = Arc::new(BranchingMemoryRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "p1",
        vec![vec!["Answer v1".into()], vec!["Answer v2".into()]],
    ));
    let (mut handle, join) = spawn_test_core(Arc::clone(&repo), provider);

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("p1"),
            model_id: ModelId::new("m1"),
            content: "Explain Rust".into(),
        })
        .unwrap();

    let mut conv_id = None;
    let mut first_asst_id = None;
    loop {
        match next_event(&mut handle).await {
            ControlEvent::ConversationLoaded { conversation, .. } => {
                conv_id = Some(conversation.id);
            }
            ControlEvent::MessagePersisted { message, .. }
                if message.role == MessageRole::Assistant =>
            {
                first_asst_id = Some(message.id);
            }
            ControlEvent::GenerationCompleted { .. } => break,
            _ => {}
        }
    }
    let cid = conv_id.unwrap();
    let a1 = first_asst_id.unwrap();

    // Regenerate must emit ConversationBranchInfo immediately upon persisting v2.
    handle
        .send_command(AppCommand::RegenerateMessage {
            conversation_id: cid.clone(),
            message_id: a1.clone(),
        })
        .unwrap();

    let mut branch_info_after_regen = None;
    let mut second_asst_id = None;
    loop {
        match next_event(&mut handle).await {
            ControlEvent::MessagePersisted { message, .. }
                if message.role == MessageRole::Assistant =>
            {
                second_asst_id = Some(message.id);
            }
            ControlEvent::ConversationBranchInfo {
                conversation_id,
                branch_siblings,
            } if conversation_id == cid => {
                branch_info_after_regen = Some(branch_siblings);
            }
            ControlEvent::GenerationCompleted { .. } => break,
            _ => {}
        }
    }
    let a2 = second_asst_id.unwrap();
    let siblings = branch_info_after_regen.expect("regen must emit ConversationBranchInfo");
    let info = siblings
        .get(&a2)
        .expect("v2 assistant message must carry sibling metadata");
    assert_eq!(info.sibling_ids, vec![a1.clone(), a2.clone()]);
    assert_eq!(info.active_index, 1);

    // Switch back to v1 and verify reloaded branch + active_index == 0.
    handle
        .send_command(AppCommand::SwitchMessageBranch {
            conversation_id: cid.clone(),
            target_message_id: a1.clone(),
        })
        .unwrap();

    let mut loaded_ids = None;
    let mut switched_info = None;
    while loaded_ids.is_none() || switched_info.is_none() {
        match next_event(&mut handle).await {
            ControlEvent::ConversationLoaded {
                conversation,
                messages,
            } if conversation.id == cid => {
                loaded_ids = Some(messages.into_iter().map(|m| m.id).collect::<Vec<_>>());
            }
            ControlEvent::ConversationBranchInfo {
                conversation_id,
                branch_siblings,
            } if conversation_id == cid => {
                switched_info = Some(branch_siblings);
            }
            _ => {}
        }
    }
    assert_eq!(loaded_ids.unwrap().last(), Some(&a1));
    assert_eq!(switched_info.unwrap().get(&a1).unwrap().active_index, 0);

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn search_conversations_short_circuits_empty_and_forwards_fts_hits() {
    let repo = Arc::new(BranchingMemoryRepo::default());
    let provider = Arc::new(ScriptedProvider::new("p1", vec![vec!["ok".into()]]));
    let (mut handle, join) = spawn_test_core(Arc::clone(&repo), provider);

    let cid = ConversationId::new("conv-search");
    repo.create_conversation(ConversationRecord {
        id: cid.clone(),
        title: "Vulkan Notes".into(),
        provider_id: None,
        model_id: None,
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 1,
        updated_at: 1,
    })
    .await
    .unwrap();
    repo.append_message(Message {
        id: MessageId::new("m-vulkan"),
        conversation_id: cid.clone(),
        parent_id: None,
        role: MessageRole::User,
        content: "Compare Vulkan and ROCm backends".into(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 2,
        completed_at: Some(2),
    })
    .await
    .unwrap();

    // Empty query returns immediately with empty hits.
    handle
        .send_command(AppCommand::SearchConversations {
            request_id: 1,
            query: "   ".into(),
            limit: 10,
        })
        .unwrap();
    match next_event(&mut handle).await {
        ControlEvent::SearchResults {
            request_id, hits, ..
        } => {
            assert_eq!(request_id, 1);
            assert!(hits.is_empty());
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Matching query returns FTS hits.
    handle
        .send_command(AppCommand::SearchConversations {
            request_id: 2,
            query: "Vulkan".into(),
            limit: 10,
        })
        .unwrap();
    match next_event(&mut handle).await {
        ControlEvent::SearchResults {
            request_id, hits, ..
        } => {
            assert_eq!(request_id, 2);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].conversation_id, cid);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn send_ephemeral_message_streams_filters_samplers_cancels_and_writes_zero_repo_rows() {
    let repo = Arc::new(BranchingMemoryRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "p1",
        vec![vec!["Hello ".into(), "ephemeral!".into()]],
    ));
    let (mut handle, join) = spawn_test_core(Arc::clone(&repo), Arc::clone(&provider));

    let temp_cid = ConversationId::new("temp-conv-1");
    let asst_id = MessageId::new("temp-asst-1");
    handle
        .send_command(AppCommand::SendEphemeralMessage {
            conversation_id: temp_cid.clone(),
            assistant_message_id: asst_id.clone(),
            provider_id: ProviderId::new("p1"),
            model_id: ModelId::new("m1"),
            history: vec![ChatMessage {
                role: MessageRole::User,
                content: "Secret temporary prompt".into(),
            }],
            system_prompt: "Be brief.".into(),
            params: SamplingParams {
                temperature: Some(0.5),
                top_k: Some(40), // Must be stripped because supports_extended_samplers == Unsupported
                ..SamplingParams::default()
            },
        })
        .unwrap();

    let mut started = false;
    let mut completed = false;
    let mut deltas = String::new();
    while !completed {
        let ev = next_event(&mut handle).await;
        for d in handle.drain_stream_deltas() {
            deltas.push_str(&d.content_append);
        }
        match ev {
            ControlEvent::GenerationStarted {
                conversation_id,
                message_id,
                ..
            } => {
                assert_eq!(conversation_id, temp_cid);
                assert_eq!(message_id, asst_id);
                started = true;
            }
            ControlEvent::GenerationCompleted {
                conversation_id,
                message_id,
            } => {
                assert_eq!(conversation_id, temp_cid);
                assert_eq!(message_id, asst_id);
                completed = true;
            }
            ControlEvent::MessagePersisted { .. } | ControlEvent::ConversationLoaded { .. } => {
                panic!("ephemeral chat must never emit persisted conversation/message events");
            }
            _ => {}
        }
    }
    for d in handle.drain_stream_deltas() {
        deltas.push_str(&d.content_append);
    }

    assert!(started);
    assert_eq!(deltas, "Hello ephemeral!");
    assert_eq!(
        repo.total_writes(),
        0,
        "ephemeral chat must perform ZERO repository writes"
    );
    let sent = provider.requests.lock().unwrap().pop().unwrap();
    assert_eq!(sent.params.temperature, Some(0.5));
    assert_eq!(
        sent.params.top_k, None,
        "extended samplers must be stripped when model reports Unsupported"
    );
    assert_eq!(sent.messages[0].role, MessageRole::System);
    assert_eq!(sent.messages[0].content, "Be brief.");

    // Also verify CancelGeneration stops an active ephemeral stream cleanly with 0 repo writes.
    let gate = Arc::new(Notify::new());
    *provider.hold_cancel.lock().unwrap() = Some(Arc::clone(&gate));
    let cancel_cid = ConversationId::new("temp-conv-cancel");
    let cancel_asst = MessageId::new("temp-asst-cancel");
    handle
        .send_command(AppCommand::SendEphemeralMessage {
            conversation_id: cancel_cid.clone(),
            assistant_message_id: cancel_asst.clone(),
            provider_id: ProviderId::new("p1"),
            model_id: ModelId::new("m1"),
            history: vec![ChatMessage {
                role: MessageRole::User,
                content: "Cancel me".into(),
            }],
            system_prompt: String::new(),
            params: SamplingParams::default(),
        })
        .unwrap();

    gate.notified().await;
    handle
        .send_command(AppCommand::CancelGeneration {
            conversation_id: cancel_cid.clone(),
        })
        .unwrap();

    loop {
        if let ControlEvent::GenerationStopped {
            conversation_id,
            message_id,
        } = next_event(&mut handle).await
        {
            assert_eq!(conversation_id, cancel_cid);
            assert_eq!(message_id, cancel_asst);
            break;
        }
    }
    assert_eq!(repo.total_writes(), 0);
    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}
